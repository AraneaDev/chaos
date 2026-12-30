use super::*;
use crate::find::FindOptions;
use crate::mutant::Mutator;
use crate::{php, python, rust, typescript};
use std::path::Path;

/// The changes of `src`, which is PHP when it starts with `<?php`.
fn found(src: &str, off: &[Mutator]) -> Found {
    let options = FindOptions {
        off: off.to_vec(),
        ..FindOptions::default()
    };
    let found = if src.starts_with("<?php") {
        php::find::find_mutants(src, Path::new("a.php"), &options)
    } else {
        typescript::find::find_mutants(src, Path::new("a.ts"), &options)
    };
    found.unwrap_or_else(|error| panic!("{error}: {src}"))
}

fn shown(found: &Found, id: u32) -> String {
    let m = found.mutants.iter().find(|m| m.id == id).unwrap();
    format!("{} -> {}", m.original, m.replacement)
}

/// The covered changes of `src` as `change | cover`, when `missing` cannot cover.
fn covered_without(src: &str, off: &[Mutator], missing: &str) -> Vec<String> {
    let found = found(src, off);
    let can_cover = |id| missing.is_empty() || shown(&found, id) != missing;
    let covered = covered(&found, &can_cover);
    let line = |id: &u32| found.mutants.iter().find(|m| m.id == *id).unwrap().line;
    for (id, by) in &covered {
        assert!(!covered.contains_key(by), "covered itself: {src}");
        assert_eq!(line(id), line(by), "{src}");
        assert!(can_cover(*by), "{src}");
    }
    (covered.iter())
        .map(|(id, by)| format!("{} | {}", shown(&found, *id), shown(&found, *by)))
        .collect()
}

fn covered_in(src: &str) -> Vec<String> {
    covered_without(src, &[], "")
}

/// The same test in both languages. `$` stands in front of each name in PHP.
fn both(test: &str) -> [String; 2] {
    let script = test.replace('$', "");
    [
        format!("<?php if ({test}) {{ f(); }}"),
        format!("if ({script}) {{ f(); }}"),
    ]
}

/// Checks what covers what in `if (test)`, and that each of these is made after all when none of
/// the others can cover it. `expected` has the replacements.
fn covers(test: &str, expected: &[(&str, &str)]) {
    for src in both(test) {
        only_covers(&src, expected);
    }
}

fn only_covers(src: &str, expected: &[(&str, &str)]) {
    let is_php = src.starts_with("<?php");
    let written = |text: &str| {
        if is_php {
            text.to_string()
        } else {
            text.replace('$', "")
        }
    };
    let all = found(src, &[]);
    let pairs = covered(&all, &|_| true);
    let replacement = |id: u32| {
        let m = all.mutants.iter().find(|m| m.id == id).unwrap();
        m.replacement.clone()
    };
    let mut got: Vec<(String, String)> = (pairs.iter())
        .map(|(id, by)| (replacement(*id), replacement(*by)))
        .collect();
    let mut expected: Vec<(String, String)> = (expected.iter())
        .map(|(change, by)| (written(change), written(by)))
        .collect();
    got.sort();
    expected.sort();
    assert_eq!(got, expected, "{src}");
    for (id, by) in &pairs {
        // Another one can take over, but never the one that is not there.
        let others = covered(&all, &|other| other != *by);
        assert_ne!(others.get(id), Some(by), "{src}");
        assert!(!others.contains_key(by) || others[by] != *id, "{src}");
    }
    assert!(covered(&all, &|_| false).is_empty(), "{src}");
}

#[test]
fn an_order() {
    covers(
        "$a < $b",
        &[
            ("true", "$a <= $b"),
            ("$a == $b", "false"),
            ("$a > $b", "false"),
            ("$a >= $b", "false"),
            ("$a === $b", "false"),
            ("$a !== $b", "$a != $b"),
        ],
    );
    covers(
        "$a > $b",
        &[
            ("true", "$a >= $b"),
            ("$a == $b", "false"),
            ("$a < $b", "false"),
            ("$a <= $b", "false"),
            ("$a === $b", "false"),
            ("$a !== $b", "$a != $b"),
        ],
    );
}

#[test]
fn an_order_that_takes_what_is_equal() {
    only_covers(
        "<?php if ($a <= $b) { f(); }",
        &[
            ("false", "$a == $b"),
            ("$a != $b", "true"),
            ("$a !== $b", "true"),
            ("$a > $b", "$a == $b"),
            ("$a >= $b", "$a == $b"),
            ("$a === $b", "$a == $b"),
        ],
    );
    only_covers(
        "<?php if ($a >= $b) { f(); }",
        &[
            ("false", "$a == $b"),
            ("$a != $b", "true"),
            ("$a !== $b", "true"),
            ("$a < $b", "$a == $b"),
            ("$a <= $b", "$a == $b"),
            ("$a === $b", "$a == $b"),
        ],
    );
    // Two dates of the same time are not `==` but `<=`, and `undefined` is the other way around.
    only_covers(
        "if (a <= b) f();",
        &[("false", "a < b"), ("a > b", "a >= b")],
    );
    let beside_five = |turned| {
        [
            ("false", "$a > 5"),
            ("$a !== 5", "true"),
            ("$a < 5", turned),
        ]
    };
    only_covers("<?php if ($a >= 5) { f(); }", &beside_five("$a > 5"));
    let with_number = [&beside_five("$a <= 5")[..], &[("5 + 1", "$a > 5")]].concat();
    only_covers("if (a >= 5) f();", &with_number);
}

#[test]
fn being_equal() {
    only_covers(
        "<?php if ($a == 'x') { f(); }",
        &[
            ("true", "$a >= 'x'"),
            ("$a != 'x'", "$a >= 'x'"),
            ("$a > 'x'", "$a >= 'x'"),
            ("$a < 'x'", "$a <= 'x'"),
        ],
    );
    only_covers(
        "if (a == 'x') f();",
        &[
            ("a != 'x'", "false"),
            ("a > 'x'", "false"),
            ("a < 'x'", "false"),
        ],
    );
    let turned = [
        ("$a == 'x'", "true"),
        ("$a <= 'x'", "true"),
        ("$a >= 'x'", "true"),
    ];
    only_covers("if (a != 'x') f();", &turned);
    let by_order = [&turned[..], &[("false", "$a < 'x'")]].concat();
    only_covers("<?php if ($a != 'x') { f(); }", &by_order);
}

#[test]
fn being_the_same() {
    let turned = [
        ("$a !== 'x'", "false"),
        ("$a > 'x'", "false"),
        ("$a < 'x'", "false"),
    ];
    only_covers("if (a === 'x') f();", &turned);
    let by_order = [&turned[..], &[("true", "$a >= 'x'")]].concat();
    only_covers("<?php if ($a === 'x') { f(); }", &by_order);
    let turned = [
        ("$a === 'x'", "true"),
        ("$a <= 'x'", "true"),
        ("$a >= 'x'", "true"),
    ];
    only_covers("if (a !== 'x') f();", &turned);
    let by_order = [&turned[..], &[("false", "$a < 'x'")]].concat();
    only_covers("<?php if ($a !== 'x') { f(); }", &by_order);
    // The change to `==` covers nothing and is always made.
    only_covers(
        "<?php if ($a === $b) { f(); }",
        &[
            ("$a !== $b", "false"),
            ("$a != $b", "false"),
            ("$a > $b", "false"),
            ("$a < $b", "false"),
        ],
    );
}

/// A symbol or an object without a prototype raises beside `<`, two PHP objects that hold each other
/// end the program, and an object beside a number gives a warning. None of them does so beside
/// `===`, so a cover that can be caught that way says nothing about "always true".
#[test]
fn what_can_raise_covers_nothing_that_can_not() {
    let covers_of = |test: &str, script: bool| -> Vec<String> {
        let [php, js] = both(test);
        let covered = covered_in(if script { &js } else { &php });
        (covered.iter())
            .map(|c| c.rsplit(" -> ").next().unwrap().to_string())
            .collect()
    };
    let has = |covers: &[String], operators: &[&str]| {
        (covers.iter()).any(|c| operators.iter().any(|op| c.contains(&format!(" {op} "))))
    };
    let order = ["<", "<=", ">", ">="];
    let loose = ["==", "!=", "<", "<=", ">", ">="];
    // Also with a call that keeps the constants from covering.
    for left in ["$a", "$a[0]", "f()"] {
        for right in ["$b", "5", "'x'", "true"] {
            for op in ["===", "!=="] {
                let test = format!("{left} {op} {right}");
                assert!(!has(&covers_of(&test, true), &loose), "{test}");
                let is_safe = ["'x'", "true"].contains(&right);
                let found = has(&covers_of(&test, false), &loose);
                assert_eq!(found, is_safe, "{test}");
            }
            for op in ["==", "!="] {
                let test = format!("{left} {op} {right}");
                assert!(!has(&covers_of(&test, true), &order), "{test}");
                let found = has(&covers_of(&test, false), &order);
                assert_eq!(found, right != "$b", "{test}");
            }
        }
    }
}

#[test]
fn undefined_is_the_same_without_an_order() {
    only_covers(
        "if (a === b) f();",
        &[
            ("a !== b", "false"),
            ("a != b", "false"),
            ("a > b", "false"),
            ("a < b", "false"),
        ],
    );
    only_covers(
        "if (a === undefined) f();",
        &[("a !== undefined", "false"), ("a != undefined", "false")],
    );
}

#[test]
fn null_has_no_order() {
    covers(
        "$a === null",
        &[("$a !== null", "false"), ("$a != null", "false")],
    );
    let loose = |by| [("$a != null", by), ("$a !== null", "true")];
    only_covers("<?php if ($a == null) { f(); }", &loose("false"));
    only_covers("if (a == null) f();", &loose("true"));
}

#[test]
fn a_whole_number_beside_a_comparison() {
    // Of `5 + 1` and `5 - 1` the one that moves the limit over the number itself.
    for (test, number, by) in [
        ("$a < 5", "5 + 1", "$a <= 5"),
        ("$a <= 5", "5 - 1", "$a < 5"),
        ("$a > 5", "5 - 1", "$a >= 5"),
        ("$a >= 5", "5 + 1", "$a > 5"),
        ("5 < $a", "5 - 1", "5 <= $a"),
        ("5 <= $a", "5 + 1", "5 < $a"),
        ("5 > $a", "5 + 1", "5 >= $a"),
        ("5 >= $a", "5 - 1", "5 > $a"),
    ] {
        let numbers = |src: &str| -> Vec<String> {
            let covered = covered_in(src).into_iter();
            covered.filter(|c| c.starts_with("5 ->")).collect()
        };
        let [php, script] = both(test);
        let expected = format!("5 -> {number} | {test} -> {by}").replace('$', "");
        assert_eq!(numbers(&script), [expected], "{script}");
        // `true >= 5` is true in PHP, and `true > 5` and `true > 4` are both false.
        assert!(numbers(&php).is_empty(), "{php}");
    }
    for test in ["$a === 5", "5 === $a", "$a !== 5"] {
        for src in both(test) {
            let covered = covered_in(&src);
            let numbers = covered.iter().filter(|c| c.starts_with("5 ->"));
            assert_eq!(numbers.count(), 2, "{src}");
        }
    }
    // `==` is not in the list, and 4.5 is more than 4.
    for test in ["$a == 5", "$a > 4.5", "$a + 5 > $b", "$a > -5"] {
        for src in both(test) {
            assert!(
                !covered_in(&src).iter().any(|c| c.starts_with(['4', '5'])),
                "{src}"
            );
        }
    }
}

#[test]
fn a_test_that_is_turned_around() {
    covers("$a", &[("!$a", "false")]);
    covers("!$a", &[("$a", "false")]);
    only_covers(
        "if (a instanceof B) f();",
        &[("!(a instanceof B)", "false")],
    );
    only_covers(
        "<?php if ($a instanceof B) { f(); }",
        &[("!$a instanceof B", "false")],
    );
    // As a value there is no other change of the same place.
    assert!(covered_in("x = !a;").is_empty());
    assert!(covered_in("<?php $x = !$a;").is_empty());
}

#[test]
fn a_row_of_and() {
    let turned = [
        ("!($a && $b)", "false"),
        ("!$a && !$b", "false"),
        ("!$a", "false"),
        ("!$b", "false"),
    ];
    only_covers("if (a && b) f();", &turned);
    let xor = [&turned[..], &[("$a xor $b", "false")]].concat();
    only_covers("<?php if ($a && $b) { f(); }", &xor);
    let low = "<?php if ($a and $b) { f(); }";
    assert_eq!(covered_in(low).len(), xor.len(), "{low}");
}

#[test]
fn a_row_of_or() {
    // `xor` differs only where both are true, which nothing else is about.
    covers(
        "$a || $b",
        &[
            ("!($a || $b)", "false"),
            ("!$a || !$b", "true"),
            ("!$a", "true"),
            ("!$b", "true"),
        ],
    );
}

/// The side behind the operator that changes says the same as the row that is always true.
#[test]
fn the_last_side_of_a_row() {
    let with = |src: &str, change: &str| {
        let covered = covered_in(src);
        let of_row = covered
            .into_iter()
            .find(|c| c.starts_with(&format!("{change} |")));
        of_row.map(|c| c.split_once(" | ").unwrap().1.to_string())
    };
    let by = |text: &str| Some(text.to_string());
    let and = "if (a && b instanceof C) f();";
    let row = "a && b instanceof C";
    let last = by("b instanceof C -> true");
    assert_eq!(with(and, &format!("{row} -> true")), last);
    assert_eq!(with(and, &format!("{row} -> a || b instanceof C")), last);
    assert_eq!(with(and, &format!("{row} -> a ?? b instanceof C")), None);
    let or = "<?php if ($a || $b instanceof C) { f(); }";
    let row = "$a || $b instanceof C";
    let last = by("$b instanceof C -> false");
    assert_eq!(with(or, &format!("{row} -> false")), last);
    assert_eq!(with(or, &format!("{row} -> $a && $b instanceof C")), last);
    assert_eq!(with(or, &format!("{row} -> $a xor $b instanceof C")), None);
    // What covers the last side covers the row too.
    let covered = with("if (a && b > c) f();", "a && b > c -> true");
    assert_eq!(covered, by("b > c -> b >= c"));
    // In a longer row the side behind the operator that changes, not the last one of all.
    let long = "if (a && b instanceof C && d) f();";
    let change = "a && b instanceof C -> a || b instanceof C";
    assert_eq!(with(long, change), by("b instanceof C -> true"));
    assert_eq!(with(long, "a && b instanceof C && d -> true"), None);
}

#[test]
fn a_side_is_covered_by_its_row() {
    only_covers(
        "if (a && b === 'x') f();",
        &[
            ("!a", "false"),
            ("!a && !(b === 'x')", "false"),
            ("b !== 'x'", "false"),
            ("b > 'x'", "false"),
            ("b < 'x'", "false"),
            ("!(a && b === 'x')", "false"),
            ("a || b === 'x'", "true"),
            ("true", "true"),
        ],
    );
}

/// `!a && b` is caught by a test that sees that `mark` is called, "always false" too, and so a
/// change that still calls it can be the only one that survives.
#[test]
fn a_call_with_an_effect_keeps_what_calls_it() {
    for src in [
        "if (repo.mark(id)) f();",
        "if (!repo.mark(id)) f();",
        "if (a && repo.mark(id)) f();",
        "if (repo.mark(id) || a) f();",
        "if (a && (b = c)) f();",
        "if (a && b++) f();",
        "if (a && new B()) f();",
        "if (a && delete b.c) f();",
        "if (items.some(check)) f();",
        "async () => { if (a && await b) f(); };",
        "function* g() { if (a && (yield b)) f(); }",
        "if (a && tag`b`) f();",
        "if (cache.has(key)) f();",
        "if (api.get(id) === 1) f();",
        "if (RE.test(name)) f();",
        "if (/a/g.test(name)) f();",
        "if (/a/y.test(name)) f();",
        "if (name.match(pattern)) f();",
        "if (/a/.exec(name)) f();",
        "if (room.join(name)) f();",
        "if (job.at(5)) f();",
        "if (pane.split('left')) f();",
        "if (store.keys()) f();",
        "if (test(a)) f();",
        "if (includes(a)) f();",
        "if (repo.isArray(a)) f();",
        "if (queue.max(a)) f();",
        "<?php if (class_exists($a)) { f(); }",
        "<?php if (is_callable($a)) { f(); }",
        "<?php if ($repo->mark($id)) { f(); }",
        "<?php if ($repo->count()) { f(); }",
        "<?php if (Repo::mark($id)) { f(); }",
        "<?php if (mark($id)) { f(); }",
        "<?php if ($a && ($b = $c)) { f(); }",
        "<?php if ($a && $b--) { f(); }",
        "<?php if ($a && --$b) { f(); }",
        "<?php if ($a && new B()) { f(); }",
        "<?php if ($a && preg_match($b, $c, $d)) { f(); }",
        "<?php if (array_filter($a, 'check')) { f(); }",
        "<?php function strlen($a) { return g($a); } if (strlen($a)) { f(); }",
    ] {
        assert_eq!(covered_in(src), [] as [&str; 0], "{src}");
    }
    for src in [
        "if (name.startsWith('a')) f();",
        "if (items.some((item) => item.done)) f();",
        "if (/a/i.test(name)) f();",
        "if (name.match(/a/)) f();",
        "if (Array.isArray(a)) f();",
        "if (Object.keys(a).includes(b)) f();",
        "if (Math.max(a, b)) f();",
        "if (Number.isNaN(a)) f();",
        "if (Boolean(a)) f();",
        "<?php if (str_starts_with($name, 'a')) { f(); }",
        "<?php if (\\count($items)) { f(); }",
        "<?php if (array_filter($a, fn($b) => $b > 1)) { f(); }",
        "<?php if (isset($a) && !empty($b)) { f(); }",
        "<?php if (preg_match($a, $b)) { f(); }",
    ] {
        assert!(!covered_in(src).is_empty(), "{src}");
    }
    // What still works it out covers the rest as before.
    only_covers(
        "<?php if (f() < $b) { f(); }",
        &[
            ("true", "f() <= $b"),
            ("f() == $b", "f() <= $b"),
            ("f() >= $b", "f() <= $b"),
            ("f() !== $b", "f() != $b"),
        ],
    );
}

/// `x = a && b` can also be `undefined`, which a test tells from `false`.
#[test]
fn a_row_as_a_value_in_javascript() {
    assert!(covered_in("x = a && b;").is_empty());
    assert!(covered_in("x = !a || !b;").is_empty());
    assert_eq!(covered_in("x = !(a && b);").len(), 3);
    assert_eq!(covered_in("<?php $x = $a && $b;").len(), 5);
    let covered = covered_in("x = a instanceof B && c instanceof D;");
    assert!(
        covered.contains(&"a instanceof B -> !(a instanceof B) | a instanceof B -> true".into())
    );
}

/// The line has to keep a change that says the same, so one on another line does not count.
#[test]
fn a_cover_stands_on_the_same_line() {
    for src in ["<?php if ($a\n && $b\n) { f(); }", "if (a\n && b\n) f();"] {
        let covered = covered_in(src);
        assert!(covered.iter().any(|c| c.contains("a -> !")), "{covered:?}");
        assert!(!covered.iter().any(|c| c.starts_with("$b")), "{covered:?}");
        assert!(!covered.iter().any(|c| c.starts_with("b ")), "{covered:?}");
    }
}

#[test]
fn what_is_off_covers_nothing() {
    let without = |off| covered_without("if (a < b) f();", &[off], "");
    assert_eq!(
        without(Mutator::Condition),
        [
            "a < b -> a == b | a < b -> a === b",
            "a < b -> a >= b | a < b -> a > b",
            "a < b -> a !== b | a < b -> a != b",
        ]
    );
    // Then a `!` turns it around, which nothing but the constants can cover.
    assert_eq!(
        without(Mutator::Boundary),
        ["a < b -> !(a < b) | a < b -> false"]
    );
}

#[test]
fn a_change_comes_back_when_nothing_else_covers_it() {
    let without = |missing| covered_without("if (a) f();", &[], missing);
    assert_eq!(without("a -> false"), ["a -> !a | a -> true"]);
    // The test of a loop is never always true.
    let last = covered_without("while (a) f();", &[], "a -> false");
    assert_eq!(last, [] as [&str; 0]);
}

#[test]
fn python_and_rust_keep_all_changes() {
    let options = FindOptions::default();
    let src = "def f(a, b):\n    if a < b and a:\n        return 1\n";
    let found = python::find::find_mutants(src, &options).unwrap();
    assert!(!found.mutants.is_empty() && covered(&found, &|_| true).is_empty());
    let src = "fn f(a: i32, b: i32) -> bool { a < b && a == 5 }";
    let found = rust::find::find_mutants(src, &options).unwrap();
    assert!(!found.mutants.is_empty() && covered(&found, &|_| true).is_empty());
}
