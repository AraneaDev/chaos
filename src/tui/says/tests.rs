use super::*;
use crate::find::FindOptions;
use crate::{php, python, rust, typescript};
use std::path::Path;

fn found(file: &str, source: &str) -> Vec<Mutant> {
    let options = FindOptions {
        strings: true,
        ..FindOptions::default()
    };
    let path = Path::new(file);
    match Language::of(path).unwrap() {
        Language::Python => python::find::find_mutants(source, &options),
        Language::TypeScript => typescript::find::find_mutants(source, path, &options),
        Language::Php => php::find::find_mutants(source, path, &options),
        Language::Rust => rust::find::find_mutants(source, &options),
    }
    .unwrap()
    .mutants
}

fn around<'a>(file: &str, source: &'a str) -> Around<'a> {
    let language = Language::of(Path::new(file)).unwrap();
    Around { source, language }
}

fn all_said(file: &str, source: &str) -> Vec<String> {
    let all = found(file, source);
    let says = all.iter().map(|m| mistake(m, around(file, source)));
    says.collect()
}

/// The first change with this replacement, in words and with its test.
fn said(file: &str, source: &str, replacement: &str) -> (String, String) {
    let around = around(file, source);
    let all = found(file, source);
    let mutant = all.iter().find(|m| m.replacement == replacement);
    let mutant = mutant.unwrap_or_else(|| {
        let all: Vec<&str> = all.iter().map(|m| m.replacement.as_str()).collect();
        panic!("{replacement} is not in {all:#?}")
    });
    (mistake(mutant, around), test(mutant, around))
}

const PRICE: &str = "\
def price(total, items):
    if total > 20 and items:
        log(total, str(items))
        return total * 0.9
    for item in items:
        if not item.ok:
            continue
        total += 1
    names = [\"a\", \"b\"]
    return names
";

#[test]
fn python_in_plain_words() {
    let cases = [
        (
            "total >= 20",
            "exactly 20 goes unnoticed",
            "Call price() so that total is exactly 20, and check something that the mistake changes.",
        ),
        (
            "total > 20 or items",
            "and can be or",
            "Write a test of price() that fails when and becomes or.",
        ),
        (
            "total / 0.9",
            "* can be /",
            "Write a test of price() that fails when * becomes /.",
        ),
        (
            "break",
            "this loop can stop here",
            "Write a test of price() that fails when this loop stops here.",
        ),
        (
            "item.ok",
            "item.ok can be the opposite",
            "Write a test of price() that fails when item.ok becomes the opposite.",
        ),
    ];
    for (replacement, says, test) in cases {
        let (is, its_test) = said("a.py", PRICE, replacement);
        assert_eq!((is.as_str(), its_test.as_str()), (says, test));
    }
    let all = all_said("a.py", PRICE);
    for says in [
        "total > 20 and items can be false",
        "log() can be left out",
        "0.9 can be another number",
        "[\"a\", \"b\"] can be empty",
    ] {
        assert!(all.iter().any(|it| it == says), "{says}: {all:#?}");
    }
}

#[test]
fn brackets_that_rust_needs_are_not_in_the_words() {
    let source = "fn a(b: &str) -> bool { b.len() * 2 > MOST }\n";
    let all = all_said("a.rs", source);
    assert!(all.iter().any(|it| it == "* can be /"), "{all:#?}");
    assert!(
        all.iter().any(|it| it == "exactly MOST goes unnoticed"),
        "{all:#?}"
    );
    assert!(all.iter().all(|it| !it.contains("(MOST)")), "{all:#?}");
}

#[test]
fn a_call_is_told_by_its_names() {
    let names = |code: &str| only_names(code);
    assert_eq!(names("log(a, b(c))").unwrap(), "log()");
    assert_eq!(names("a(b).map(c).join()").unwrap(), "a().map().join()");
    assert_eq!(
        names("$this->siren->sound(3);").unwrap(),
        "$this->siren->sound()"
    );
    assert_eq!(names("Run::finish(1)?;").unwrap(), "Run::finish()?");
    assert_eq!(names("[a].each(b)"), None);
    assert_eq!(names("new A(b)"), None);
}

#[test]
fn php_and_typescript_in_plain_words() {
    let php = "<?php\nfunction a(?B $b) {\n    try { b(); } finally { c(); }\n    return $b?->name() === null;\n}\n";
    let all = all_said("a.php", php);
    for says in [
        "the word finally can be left out",
        "the ? here can be left out",
        "c() can be left out",
    ] {
        assert!(all.iter().any(|it| it == says), "{says}: {all:#?}");
    }
    let ts =
        "export function a(b: string) {\n  const c = 1\n  return /^\\w+$/.test(b) ? -c : null\n}\n";
    let all = all_said("a.ts", ts);
    let says = "/^\\w+$/ can be another pattern";
    assert!(all.iter().any(|it| it == says), "{says}: {all:#?}");
}

/// Whatever the change is, the words are one short line, and the test is a sentence.
#[test]
fn every_change_is_told_in_one_line() {
    let files = [
        ("a.py", include_str!("../../../bench/compare_python.py")),
        ("a.php", include_str!("../../../bench/thin_tests.php")),
        ("a.rs", include_str!("../says.rs")),
    ];
    for (file, source) in files {
        let around = around(file, source);
        let all = found(file, source);
        assert!(all.len() > 50, "{file}");
        for mutant in &all {
            let says = mistake(mutant, around);
            let test = test(mutant, around);
            let is_fine = !says.contains('\n')
                && says.contains(" can be ")
                    | says.contains(" can ")
                    | says.ends_with(" goes unnoticed")
                && says.chars().count() <= 2 * MOST + 8
                && !says.starts_with(' ')
                && !says.contains("  ");
            assert!(is_fine, "{mutant:?}: {says}");
            assert!(test.ends_with('.') && !test.contains('\n'), "{test}");
        }
    }
}

/// Every kind of change that the four languages make, in odd code. `CHAOS_DRAW=1` writes the
/// tables again: read them then, because each sentence has to be true.
#[test]
fn a_table_of_every_kind_of_change() {
    let is_new = std::env::var_os("CHAOS_DRAW").is_some();
    for file in ["odd.py", "odd.ts", "odd.php", "odd.rs"] {
        let path = Path::new("tests/fixtures/tui/says").join(file);
        let source = std::fs::read_to_string(&path).unwrap();
        let table = table(file, &source);
        let saved = path.with_added_extension("txt");
        if is_new {
            std::fs::write(&saved, &table).unwrap();
        }
        let saved = std::fs::read_to_string(saved).unwrap();
        for (new, old) in table.lines().zip(saved.lines()) {
            assert_eq!(new, old, "{file}");
        }
        assert_eq!(table.lines().count(), saved.lines().count(), "{file}");
    }
}

/// The same words once for each kind, and of an operator only the first that it becomes.
fn table(file: &str, source: &str) -> String {
    let around = around(file, source);
    let mut seen = std::collections::HashSet::new();
    let mut rows = Vec::new();
    for mutant in found(file, source) {
        let (says, test) = (mistake(&mutant, around), test(&mutant, around));
        let is_operator = |code: &str| !code.contains(char::is_alphanumeric);
        let key = match says.split_once(" can be ") {
            Some((old, new)) if is_operator(old) && is_operator(new) => old.to_string(),
            _ => says.clone(),
        };
        if seen.insert((mutant.mutator, mutant.function.clone(), key)) {
            let cut = |text: String| text.chars().take(90).collect::<String>();
            rows.push(format!(
                "{:?} {} {}\n    {}\n    {says}\n    {test}\n",
                mutant.mutator,
                mutant.line,
                mutant.function,
                cut(change(&mutant)),
            ));
        }
    }
    rows.sort_by_key(|row| row.split(' ').next().unwrap().to_string());
    rows.concat()
}

/// The rows of odd code that were wrong once.
#[test]
fn what_is_not_sure_is_told_as_the_old_and_the_new_code() {
    let php = "<?php\nfunction sum($xs, $a, $b) {\n    for ($i = 0; $i < count($xs); $i++) {\n        \
               if ($xs[$i]) { continue; }\n    }\n    try { b(); } finally { c(); }\n    \
               $m = array_map(function ($x) { return 1; }, $xs);\n    \
               return [$a <=> $b, $a ?: $b, $a || $b];\n}\n";
    let cases = [
        ("a.php", php, "break", "this loop can stop here"),
        ("a.php", php, "$i <= count($xs)", "< can be <="),
        ("a.php", php, "$b <=> $a", "$a <=> $b can be $b <=> $a"),
        ("a.php", php, "$b", "$a ?: $b can be $b"),
        (
            "a.php",
            php,
            "!$a || !$b",
            "each side of $a || $b can be the opposite",
        ),
        (
            "a.rs",
            "fn a(b: i32) -> bool { match b { 3..=9 => true, _ => false } }\n",
            "without 9",
            "9 can be left out of 3..=9",
        ),
        (
            "a.py",
            "def a(y):\n    return [-y, -1]\n",
            "not y",
            "-y can be not y",
        ),
        (
            "a.py",
            "def a(b, c, d):\n    return a > b == c\n",
            "a >= b == c",
            "> can be >=",
        ),
    ];
    for (file, source, replacement, says) in cases {
        let (is, test) = said(file, source, replacement);
        assert_eq!(is, says);
        assert!(test.contains(" fails when "), "{says}: {test}");
    }
    let bodies: Vec<String> = all_said("a.php", php)
        .into_iter()
        .filter(|says| says.contains("body") || says.contains("this code"))
        .collect();
    assert_eq!(
        bodies,
        [
            "the whole body can be left out",
            "this code can be left out",
            "the body of this function can be left out",
        ]
    );
    let rust = "pub fn a() -> i32 { b() }\n";
    let (is, test) = said("a.rs", rust, "{ 0 }");
    assert_eq!(is, "it can always return 0");
    assert_eq!(
        test,
        "Write a test of a() that fails when it always returns 0."
    );
}

#[test]
fn a_test_calls_what_it_can_reach() {
    let python = "class Cart:\n    def total(self):\n        def each(x):\n            return x\n";
    let ts = "class Cart { total() { const each = (x) => x } }\nconst cart = { total() {} }\n";
    let to_call = |file: &str, source, name: &str| owner::to_call(name, around(file, source));
    let cases = [
        ("a.py", python, "Cart.total", Some("Cart.total()")),
        ("a.py", python, "Cart.total.each", Some("Cart.total()")),
        ("a.ts", ts, "Cart.total", Some("Cart.total()")),
        // From the text alone it is not sure what these are.
        ("a.ts", ts, "Cart.total.each", None),
        ("a.ts", ts, "cart.total", None),
        ("a.ts", ts, "Cart", None),
        ("a.ts", ts, "<module>", None),
        ("a.rs", "fn a() { fn b() {} }", "a::b", Some("a()")),
        (
            "a.rs",
            "impl Cart { fn b() {} }",
            "Cart::b",
            Some("Cart::b()"),
        ),
    ];
    for (file, source, name, calls) in cases {
        assert_eq!(to_call(file, source, name).as_deref(), calls, "{name}");
    }
}

#[test]
fn a_number_is_worked_out() {
    let cases = [
        ("65 + 1", Some("66")),
        ("(2 + 1)", Some("3")),
        ("0 - 1", Some("-1")),
        ("1_000 + 1", Some("1001")),
        ("1.5 + 1", Some("2.5")),
        ("0xff + 1", None),
        ("9223372036854775807 + 1", None),
        ("usize::MAX", None),
    ];
    for (code, number) in cases {
        assert_eq!(code::worked_out(code).as_deref(), number, "{code}");
    }
}
