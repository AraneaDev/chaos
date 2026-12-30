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

/// The covered changes of `src` as `change | cover`, by their texts, in the order of the letters.
fn in_python(src: &str) -> Vec<String> {
    let found = python::find::find_mutants(src, &FindOptions::default())
        .unwrap_or_else(|error| panic!("{error}: {src}"));
    let text = |id: u32| {
        let m = found.mutants.iter().find(|m| m.id == id).unwrap();
        m.replacement.clone()
    };
    let covered = covered(&found, &|_| true);
    let mut pairs: Vec<String> = (covered.iter())
        .map(|(id, by)| format!("{} | {}", text(*id), text(*by)))
        .collect();
    pairs.sort();
    pairs
}

fn python_covers(test: &str, expected: &[(&str, &str)]) {
    let mut expected: Vec<String> = (expected.iter())
        .map(|(change, by)| format!("{change} | {by}"))
        .collect();
    expected.sort();
    assert_eq!(
        in_python(&format!("if {test}:\n    f()\n")),
        expected,
        "{test}"
    );
}

/// A class with only `__lt__` can be sorted, and raises on `<=`. One without `__eq__` says that two
/// that are as large are not equal. So between two names only the constants cover.
#[test]
fn two_names_in_python() {
    let to_false = |changes: &[&'static str]| -> Vec<(&str, &str)> {
        changes.iter().map(|change| (*change, "False")).collect()
    };
    let less = ["a == b", "a > b", "a >= b", "a is b", "not a < b"];
    python_covers("a < b", &to_false(&less));
    python_covers("a <= b", &to_false(&["a > b", "not a <= b"]));
    python_covers(
        "a == b",
        &to_false(&["a != b", "a < b", "a > b", "not a == b"]),
    );
    python_covers(
        "a != b",
        &[
            ("a == b", "True"),
            ("a <= b", "True"),
            ("a >= b", "True"),
            ("not a != b", "True"),
        ],
    );
    // `nan is nan` and `nan != nan`: `!=` can live where "always false" does not.
    python_covers("a is b", &to_false(&["a is not b", "a < b", "a > b"]));
    python_covers("a is not b", &[("a is b", "True")]);
}

#[test]
fn a_written_number_or_text_in_python() {
    python_covers(
        "a < 5",
        &[
            ("True", "a <= 5"),
            ("a == 5", "False"),
            ("a > 5", "False"),
            ("a >= 5", "False"),
            ("not a < 5", "False"),
            ("5 + 1", "a <= 5"),
        ],
    );
    python_covers(
        "a <= 5",
        &[
            ("False", "a == 5"),
            ("a != 5", "True"),
            ("a > 5", "a == 5"),
            ("not a <= 5", "True"),
            ("5 - 1", "a < 5"),
        ],
    );
    // An order raises where `a` is None and `==` does not, so `<=` never covers "always true".
    python_covers(
        "a == 5",
        &[
            ("a != 5", "False"),
            ("a < 5", "False"),
            ("a > 5", "False"),
            ("not a == 5", "False"),
            ("5 + 1", "False"),
            ("5 - 1", "False"),
        ],
    );
    python_covers(
        "a != 5",
        &[
            ("a == 5", "True"),
            ("a <= 5", "True"),
            ("a >= 5", "True"),
            ("not a != 5", "True"),
            ("5 + 1", "True"),
            ("5 - 1", "True"),
        ],
    );
    // `len` gives a number too, unless it is one of the file itself.
    let has = |src: &str| in_python(src).contains(&"True | len(a) >= b".to_string());
    assert!(has("if len(a) > b:\n    f()\n"));
    assert!(!has("from x import len\nif len(a) > b:\n    f()\n"));
    let covered = in_python("if a > 'x':\n    f()\n");
    assert!(covered.contains(&"True | a >= 'x'".into()), "{covered:?}");
}

/// Beside `None` an order always raises, so it covers nothing and nothing covers it.
#[test]
fn none_in_python() {
    let of = python_covers;
    of(
        "a is None",
        &[("a is not None", "False"), ("a != None", "False")],
    );
    of(
        "a is not None",
        &[("a is None", "True"), ("a == None", "True")],
    );
    let all = ["a != None", "a is not None", "not a == None"];
    of("a == None", &all.map(|change| (change, "True")));
    of("a < None", &[]);
    of("None >= a", &[]);
}

#[test]
fn other_tests_in_python() {
    python_covers("a", &[("not a", "False")]);
    python_covers("not a", &[("a", "False")]);
    // `in` can use up an iterator, or be the call that a test looks for.
    python_covers("a in b", &[]);
    python_covers("a not in b", &[]);
    python_covers("a in b and c", &[]);
    python_covers("a in (b, c)", &[("a not in (b, c)", "False")]);
    python_covers("a not in [1, b]", &[("a in [1, b]", "False")]);
    python_covers("a in {b}", &[("a not in {b}", "False")]);
    python_covers("a in 'xyz'", &[("a not in 'xyz'", "False")]);
    python_covers("a in (b, next(c))", &[]);
    // In a chain each operator keeps all its forms.
    python_covers("a < b < c", &[("not a < b < c", "False")]);
    python_covers("a in (b,) in c", &[]);
    python_covers("a in (b,) < c", &[("not a in (b,) < c", "False")]);
}

#[test]
fn rows_in_python() {
    python_covers("a and b", &[("not a and b", "False")]);
    python_covers("a or b", &[("not a or b", "True")]);
    python_covers("a and b and c", &[("not a and b and c", "False")]);
    // This `not` only goes with `a`, which is one of two sides that decide the first half.
    python_covers("a and b or c", &[]);
    python_covers("(a or b) and c", &[("not (a or b) and c", "False")]);
    python_covers("(a and b)", &[("not (a and b)", "False")]);
    python_covers(
        "a and not b and c in (d, e)",
        &[
            ("not a and not b and c in (d, e)", "False"),
            ("b", "False"),
            ("c not in (d, e)", "False"),
        ],
    );
    python_covers(
        "a or b < 5",
        &[
            ("not a or b < 5", "True"),
            ("5 + 1", "b <= 5"),
            ("b >= 5", "b > 5"),
        ],
    );
}

/// A comparison outside a test can give any object, such as a query or a table of answers.
#[test]
fn a_comparison_that_is_a_value_in_python_keeps_its_forms() {
    for src in [
        "x = a < 5\n",
        "def f(a):\n    return a == 5\n",
        "q.filter(a.b == 5, a.c != None)\n",
        "x = [a < 5 for a in b]\n",
        "x = a and b\n",
        "x = not a\n",
        "x = f(a < 5) if b() else c\n",
    ] {
        assert_eq!(in_python(src), [""; 0], "{src}");
    }
    for src in [
        "while a < 5:\n    f()\n",
        "assert a < 5\n",
        "x = [a for a in b if a < 5]\n",
        "x = b if a < 5 else c\n",
        "if d():\n    f()\nelif a < 5:\n    g()\n",
    ] {
        let covered = in_python(src);
        assert!(
            covered.contains(&"a > 5 | False".into()),
            "{src} {covered:?}"
        );
    }
    // The value of the call is tested, not the comparison in it.
    assert_eq!(
        in_python("if len(a < 5):\n    f()\n"),
        ["not len(a < 5) | False"]
    );
}

#[test]
fn a_call_with_an_effect_in_python_keeps_what_calls_it() {
    for test in [
        "repo.mark(a)",
        "not repo.mark(a)",
        "a and repo.mark(b)",
        "repo.mark(a) or b",
        "a and (b := c)",
        "a and Item(b)",
        "cache.get(a)",
        "a in b.keys()",
        "path.exists()",
        "sum(a)",
    ] {
        python_covers(test, &[]);
    }
    let mine = "def len(a):\n    return g(a)\nif len(a):\n    f()\n";
    assert_eq!(in_python(mine), [""; 0]);
    assert_eq!(
        in_python("async def f(a):\n    if await a:\n        g()\n"),
        [""; 0]
    );
    assert_eq!(
        in_python("def f(a):\n    if (yield a):\n        g()\n"),
        [""; 0]
    );
    for test in ["len(a)", "isinstance(a, B)", "a.startswith('b')"] {
        let covered = in_python(&format!("if {test}:\n    f()\n"));
        assert_eq!(covered[0], format!("not {test} | False"));
    }
    // What still works it out covers the rest.
    python_covers(
        "g(a) < 5",
        &[
            ("True", "g(a) <= 5"),
            ("g(a) >= 5", "g(a) > 5"),
            ("not g(a) < 5", "g(a) > 5"),
            ("5 + 1", "g(a) <= 5"),
        ],
    );
}

fn in_rust(body: &str) -> Vec<String> {
    let src = format!("fn t() {{ {body} }}");
    let found = rust::find::find_mutants(&src, &FindOptions::default())
        .unwrap_or_else(|error| panic!("{error}: {src}"));
    let text = |id: u32| {
        let m = found.mutants.iter().find(|m| m.id == id).unwrap();
        m.replacement.clone()
    };
    let mut pairs: Vec<String> = (covered(&found, &|_| true).iter())
        .map(|(id, by)| format!("{} | {}", text(*id), text(*by)))
        .collect();
    pairs.sort();
    pairs
}

fn rust_covers(test: &str, expected: &[(&str, &str)]) {
    let mut expected: Vec<String> = (expected.iter())
        .map(|(change, by)| format!("{change} | {by}"))
        .collect();
    expected.sort();
    assert_eq!(in_rust(&format!("if {test} {{ f() }}")), expected, "{test}");
}

/// An order comes from one trait and `==` from another. A task in a heap often has the same place as
/// another one that it is not equal to.
#[test]
fn two_values_in_rust() {
    rust_covers(
        "a < b",
        &[
            ("true", "(a) <= (b)"),
            ("(a) == (b)", "false"),
            ("(a) > (b)", "false"),
            ("(a) >= (b)", "false"),
        ],
    );
    rust_covers(
        "a <= b",
        &[("false", "(a) < (b)"), ("(a) > (b)", "(a) < (b)")],
    );
    rust_covers("a == b", &[("(a) != (b)", "false")]);
    rust_covers("a != b", &[("(a) == (b)", "true")]);
    // Also where it is a value.
    assert_eq!(in_rust("let x = a == b;"), ["(a) != (b) | false"]);
    assert_eq!(in_rust("g(a == b)"), ["(a) != (b) | false"]);
}

#[test]
fn a_written_number_in_rust() {
    rust_covers(
        "a < 5",
        &[
            ("true", "(a) <= (5)"),
            ("(a) == (5)", "false"),
            ("(a) > (5)", "false"),
            ("(a) >= (5)", "false"),
            ("6", "(a) <= (5)"),
        ],
    );
    rust_covers(
        "a <= 5",
        &[
            ("false", "(a) < (5)"),
            ("(a) > (5)", "(a) < (5)"),
            ("(a) >= (5)", "(a) == (5)"),
            ("4", "(a) < (5)"),
        ],
    );
    rust_covers(
        "a == 5",
        &[("(a) != (5)", "false"), ("6", "false"), ("4", "false")],
    );
    let of_len = in_rust("if a <= b.len() { f() }");
    let expected = "(a) >= (b.len()) | (a) == (b.len())".to_string();
    assert!(of_len.contains(&expected), "{of_len:?}");
}

#[test]
fn rows_in_rust() {
    rust_covers(
        "a && b",
        &[
            ("!(a && b)", "false"),
            ("!a && !b", "false"),
            ("!a", "false"),
            ("!b", "false"),
        ],
    );
    rust_covers("!a", &[("a", "false")]);
    rust_covers("a.is_some()", &[("a.is_none()", "false")]);
    rust_covers(
        "a && b < 5",
        &[
            ("true", "(b) <= (5)"),
            ("true", "(b) <= (5)"),
            ("(a) || (b < 5)", "(b) <= (5)"),
            ("!(a && b < 5)", "false"),
            ("!a && !(b < 5)", "false"),
            ("!a", "false"),
            ("(b) == (5)", "false"),
            ("(b) > (5)", "false"),
            ("(b) >= (5)", "false"),
            ("6", "(b) <= (5)"),
        ],
    );
    // Nothing makes this row true or false, so its sides only have their own changes.
    rust_covers(
        "let Some(x) = a && x < 5",
        &[
            ("true", "(x) <= (5)"),
            ("(x) == (5)", "(x) <= (5)"),
            ("(x) >= (5)", "(x) <= (5)"),
            ("6", "(x) <= (5)"),
        ],
    );
}

#[test]
fn a_test_in_rust_that_can_do_more_than_answer() {
    for test in [
        "queue.pop()",
        "!it.next()",
        "seen.insert(a)",
        "flag.load(Relaxed)",
        "a.unwrap()",
        "v[i]",
        "a && v[i]",
        "check(a)",
        "read!(a)",
        "matches!(it.next(), Some(3))",
        "set.contains(&a)",
        "it.any(|x| x)",
        "a.iter().any(|x| g(x))",
        "a.iter().any(note)",
        "a.iter().all(Self::note)",
        "a.starts_with(checked)",
        "a.starts_with(HOOK)",
        "a.starts_with(&note)",
        "a.starts_with(&*note)",
        "a.starts_with(self.hook)",
        "a.starts_with(self.hook())",
        "HOOK(a)",
        "a.abs() == b",
        "a / b == c",
        "a - b == c",
        "a << b == c",
        "-a == b",
        "{ a = b; c }",
        "a?",
        "a.await",
        "a && { return; }",
    ] {
        assert_eq!(in_rust(&format!("if {test} {{}}")), [""; 0], "{test}");
    }
    for test in [
        "a.is_empty()",
        "a.starts_with('b')",
        "a.starts_with(&['b', 'c'])",
        "a.starts_with(b.as_str())",
        "a.eq_ignore_ascii_case(&b)",
        "Kind(a).is_empty()",
        "a.iter().any(|x| x.is_empty())",
        "matches!(a, Some(3))",
        "[1, 2].contains(&a)",
        "(1..5).contains(&a)",
        "a.b.c",
        "*a",
    ] {
        let covered = in_rust(&format!("if {test} {{}}"));
        assert!(
            covered.contains(&format!("!{test} | false")),
            "{test} {covered:?}"
        );
    }
    rust_covers(
        "a & b == -1",
        &[
            ("(a & b) != (-1)", "false"),
            ("-2", "false"),
            ("0", "false"),
        ],
    );
    // What still works it out covers the rest.
    rust_covers(
        "g(a) < 5",
        &[
            ("true", "(g(a)) <= (5)"),
            ("(g(a)) == (5)", "(g(a)) <= (5)"),
            ("(g(a)) >= (5)", "(g(a)) <= (5)"),
            ("6", "(g(a)) <= (5)"),
        ],
    );
}

/// The last value of a function becomes false as well, which is the same change.
#[test]
fn the_value_of_a_function_in_rust() {
    let src = "fn t(a: u8) -> bool { a == 5 }";
    let found = rust::find::find_mutants(src, &FindOptions::default()).unwrap();
    assert_eq!(covered(&found, &|_| true).len(), 3);
}

/// Changes of a pattern stand beside those of a test, and cover nothing.
#[test]
fn a_pattern_in_rust_covers_nothing() {
    let src = "match a { 1 | 2 if b => c(), Some(1..=3) => d(), _ => e() }";
    assert_eq!(in_rust(src), ["!b | false"]);
}

/// What each language leaves out of this code, as the text of the change.
fn left_out(language: &str, src: &str) -> Vec<String> {
    let options = FindOptions::default();
    let found = match language {
        "py" => python::find::find_mutants(src, &options).unwrap(),
        "ts" => typescript::find::find_mutants(src, Path::new("a.ts"), &options).unwrap(),
        "tsx" => typescript::find::find_mutants(src, Path::new("a.tsx"), &options).unwrap(),
        "php" => php::find::find_mutants(src, Path::new("a.php"), &options).unwrap(),
        _ => rust::find::find_mutants(src, &options).unwrap(),
    };
    let covered = covered(&found, &|_| true);
    let gone = found.mutants.iter().filter(|m| covered.contains_key(&m.id));
    gone.map(|m| m.replacement.clone()).collect()
}

/// Of two values one can match, and one still does when the test is turned around.
#[test]
fn what_is_asked_more_than_once_is_also_turned_around() {
    let turned = ["!=", "is not", "not ", "!"];
    let has_turned = |language: &str, src: &str| {
        let gone = left_out(language, src);
        gone.iter()
            .any(|text| turned.iter().any(|sign| text.contains(sign)))
    };
    let mut wrong: Vec<&str> = Vec::new();
    for (language, once, more) in [
        (
            "py",
            &[
                "def f(a, n):\n    if a == n: g()\n",
                "def f(a, n):\n    if a and n: g()\n",
                "def f(a, n):\n    for b in a:\n        g(b)\n    else:\n        if a is n: g()\n",
                "class A:\n    def f(a, n):\n        if a == n: g()\n",
            ][..],
            &[
                "def f(a, n):\n    for b in a:\n        if b == n: g()\n",
                "def f(a, n):\n    while a:\n        if a and n: g()\n",
                "def f(a, n):\n    while a is n: g()\n",
                "def f(a, n):\n    return [b for b in a if b == n]\n",
                "def f(a, n):\n    return {b: b for b in a if b == n}\n",
                "def f(a, n):\n    return sum(1 for b in a if b == n)\n",
                "def f(a, n):\n    return sorted(a, key=lambda b: 1 if b == n else 2)\n",
                "def f(a, n):\n    def g(b):\n        if b == n: return 1\n    return map(g, a)\n",
                "def f(n):\n    class A:\n        def g(b):\n            if b == n: h()\n",
                "class A:\n    def f(n):\n        class B:\n            def g(b):\n                if b == n: h()\n",
            ][..],
        ),
        (
            "ts",
            &[
                "function f(a, n) { if (a === n) g(); }",
                "const f = (a, n) => { if (a === n) g(); };",
                "class A { f(a, n) { if (a && n) g(); } }",
                "const A = { f(a, n) { if (a === n) g(); } };",
                "const A = { get c() { return this.b === n; } };",
                "class A { ok = this.b === n; }",
                "function f(n) { class A { static ok = a === n; } }",
                "function f(n) { class A { static accessor ok = a === n; } }",
                "function f(n) { class A { static { if (a === n) g(); } } }",
                "function f(a, n, b = a === n) {}",
                "const { b = a === n } = c;",
                "for (let i = a === n ? 1 : 2; ; ) { g(); }",
            ],
            &[
                "for (const b of a) { if (b === n) g(); }",
                "for (const b in a) { if (b && n) g(); }",
                "for (let i = 0; i === n; i++) { g(); }",
                "while (a) { if (a == n) g(); }",
                "do { g(); } while (a === n);",
                "a.filter((b) => b === n);",
                "a.map(function (b) { if (b && n) g(); });",
                "function f(a, n) { const g = (b) => { if (b === n) h(); }; a.forEach(g); }",
                "new A((b) => { if (b === n) g(); });",
                "function f(n) { function g(b) { if (b === n) h(); } }",
                "function f(n) { class A { g(b) { if (b === n) h(); } } }",
                "function f(n) { return class { get g() { return this.b === n; } }; }",
                "function f(n) { return { g(b) { if (b === n) h(); } }; }",
                "class A { f(n) { return { g(b) { if (b === n) h(); } }; } }",
                "const a = css`x ${(b) => (b === n ? 1 : 2)}`;",
                "function f(n) { class A { ok = this.b === n; } }",
                "function f(n) { return class { ok = this.b === n; }; }",
                "function f(n) { class A { accessor ok = this.b === n; } }",
                "f(class { ok = this.b === n; });",
                "function f(n) { function g(b = c === n) {} }",
                "function f(g = (b) => b === n) {}",
                "@f((b) => b === n) class A {}",
                "for (const { b = a === n } of c) { g(b); }",
                "for (const [b = a === n] in c) { g(b); }",
            ],
        ),
        (
            "tsx",
            &[
                "const a = <B c={b === n} />;",
                "const a = <B>{b === n ? 1 : 2}</B>;",
            ],
            &[
                "const a = <B c={(b) => b === n} />;",
                "const a = <B {...{ c: (b) => b === n }} />;",
                "const a = <B>{(b) => b === n}</B>;",
                "const a = <><B>{(b) => b === n}</B></>;",
                "const a = <B c={class { ok = this.b === n; }} />;",
            ],
        ),
        (
            "php",
            &[
                "<?php function f($a, $n) { if ($a === $n) g(); }",
                "<?php foreach ($a === $n ? [1] : [2] as $b) { g(); }",
                "<?php class A { function f($a, $n) { if ($a === $n) g(); } }",
                "<?php class A { public $b { get => $this->a === 2; } }",
            ],
            &[
                "<?php foreach ($a as $b) { if ($b === $n) g(); }",
                "<?php for ($i = 0; $i == $n; $i++) { g(); }",
                "<?php while ($a) { if ($a && $n) g(); }",
                "<?php do { g(); } while ($a === $n);",
                "<?php array_filter($a, fn($b) => $b === $n);",
                "<?php array_filter($a, function ($b) use ($n) { return $b === $n; });",
                "<?php function f() { function g($b, $n) { if ($b === $n) h(); } }",
                "<?php function f() { class A { function g($b, $n) { if ($b === $n) h(); } } }",
                "<?php class A { function f() { return new class { function g($b, $n) { if ($b === $n) h(); } }; } }",
                "<?php f(new class { function g($b, $n) { if ($b === $n) h(); } });",
                "<?php function f() { return new class { public $b { get => $this->a === 2; } }; }",
                "<?php function f() { class A { public $b { set { if ($value === 2) h(); } } } }",
            ],
        ),
        (
            "rs",
            &[
                "fn f() { if a == n { g(); } }",
                "fn f() { if a && n { g(); } }",
                "fn f() { for b in g(a == n) { h(); } }",
                "impl A { fn f(a: u8) { if a == n { g(); } } }",
                "mod a { fn f() {} fn g() { if a == n { h(); } } }",
            ],
            &[
                "fn f() { for b in a { if b == n { g(); } } }",
                "fn f() { for b in a { match b { b if b == 6 => g(), _ => h() } } }",
                "fn f() { while a == n { g(); } }",
                "fn f() { loop { if a && n { g(); } } }",
                "fn f() { a.iter().filter(|b| **b == n).count(); }",
                "fn f() { a.iter().filter(|b| b.is_some() && !b.is_empty()).count(); }",
                "fn f() { fn g(b: u8) { if b == n { h(); } } }",
                "fn f() { impl A { fn g(b: u8) { if b == n { h(); } } } }",
                "impl A { fn f() { trait B { fn g(b: u8) { if b == n { h(); } } } } }",
            ],
        ),
    ] {
        wrong.extend(once.iter().filter(|src| !has_turned(language, src)));
        wrong.extend(more.iter().filter(|src| has_turned(language, src)));
    }
    assert_eq!(wrong, [""; 0]);
    // So is an order, and the rest is covered there too.
    for (from, opposite) in [("<", ">="), (">=", "<"), (">", "<="), ("<=", ">")] {
        for (language, once, more) in [
            (
                "py",
                "if b SIGN 5: g()\n",
                "for b in a:\n    if b SIGN 5: g()\n",
            ),
            (
                "ts",
                "if (b SIGN 5) g();",
                "for (const b of a) { if (b SIGN 5) g(); }",
            ),
            (
                "php",
                "<?php if ($b SIGN 5) g();",
                "<?php foreach ($a as $b) { if ($b SIGN 5) g(); }",
            ),
            (
                "rs",
                "fn f() { if b SIGN 5 { g(); } }",
                "fn f() { for b in a { if b SIGN 5 { g(); } } }",
            ),
        ] {
            let has = |src: &str, sign: &str| {
                let gone = left_out(language, &src.replace("SIGN", from));
                gone.iter().any(|text| text.contains(&format!(" {sign} ")))
            };
            assert!(has(once, opposite), "{language} {from}");
            assert!(!has(more, opposite), "{language} {from}");
            let rest = left_out(language, &more.replace("SIGN", from));
            assert!(!rest.is_empty(), "{language} {from}");
        }
    }
    let gone = left_out("rs", "fn f() { for b in a { if b < 5 { g(); } } }");
    assert_eq!(gone, ["true", "(b) == (5)", "(b) > (5)", "6"]);
}
