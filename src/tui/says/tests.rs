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

/// Each change with the function it is listed under, and what a test calls to get there.
fn reached(file: &str, source: &str) -> Vec<(String, String)> {
    let mut all: Vec<(String, String)> = Vec::new();
    for mutant in found(file, source) {
        let name = owner::to_call(&mutant, around(file, source));
        let name = name.map_or("-".to_string(), |it| it.name);
        let row = (mutant.function, name);
        if !all.contains(&row) {
            all.push(row);
        }
    }
    all
}

#[test]
fn a_test_calls_what_it_can_reach() {
    let python = "\
# the class total is not a class
class Cart:
    def __init__(self):
        self.a = 1
    def total(self):
        total(self)
        def each(x):
            return x + 1
    @property
    def rows(self):
        return 2
    @lru_cache(maxsize=None)
    def kept(self):
        return 3
    def __hidden(self):
        return 4
";
    let ts = "\
export class Cart {
  #open = 1;
  constructor() { this.a = 2; }
  total(a: number) { const each = (x) => { return x + 3; }; total(4); return 5; }
  get rows() { return 6; }
  private secret() { return 7; }
  #hidden() { return 8; }
  arrow = ({ a }) => a + 9;
}
function helper() { return 10; }
function listed() { return 11; }
export const main = async (a: number) => { return 12; };
export { listed };
";
    let php = "<?php
class Cart {
    public function __construct() { $this->a = 1; }
    public static function made() { return 2; }
    private function secret() { return 3; }
}
function age() { return 4; }
";
    let rust = "\
struct Cart;
impl Cart { pub(crate) fn total() -> i32 { 1 + 2 } }
fn age() -> i32 { fn inner() -> i32 { 3 + 4 } 5 + inner() }
";
    let cases = [
        (
            "a.py",
            python,
            &[
                ("Cart.__init__", "-"),
                ("Cart.total", "Cart.total()"),
                ("Cart.total.each", "Cart.total()"),
                ("Cart.rows", "-"),
                ("Cart.kept", "Cart.kept()"),
                ("Cart.__hidden", "-"),
            ][..],
        ),
        (
            "a.ts",
            ts,
            &[
                ("Cart.constructor", "-"),
                ("Cart.total", "Cart.total()"),
                ("Cart.rows", "-"),
                ("Cart.secret", "-"),
                ("Cart.#hidden", "-"),
                ("Cart.arrow", "Cart.arrow()"),
                ("helper", "-"),
                ("listed", "listed()"),
                ("main", "main()"),
            ],
        ),
        (
            "a.php",
            php,
            &[
                ("Cart.__construct", "-"),
                ("Cart.made", "Cart.made()"),
                ("Cart.secret", "-"),
                ("age", "age()"),
            ],
        ),
        (
            "a.rs",
            rust,
            &[
                ("Cart::total", "Cart::total()"),
                ("age", "age()"),
                ("age::inner", "age()"),
            ],
        ),
    ];
    for (file, source, calls) in cases {
        let all = reached(file, source);
        for (function, call) in calls {
            let row = (function.to_string(), call.to_string());
            assert!(all.contains(&row), "{function} in {all:#?}");
            assert_eq!(
                all.iter().filter(|(f, _)| f == function).count(),
                1,
                "{all:#?}"
            );
        }
    }
}

/// Only what is a part of the value that the called function gives back can be seen there.
#[test]
fn what_is_returned_is_only_promised_when_the_change_is_in_it() {
    let cases = [
        (
            "a.ts",
            "export function a(xs) {\n  if (xs.length > 3) { log(0); }\n  return xs;\n}\n",
            false,
        ),
        (
            "a.ts",
            "export function a(xs) {\n  if (xs.length > 3) return 1;\n  return xs;\n}\n",
            false,
        ),
        (
            "a.ts",
            "export function a(x) { return x > 3 && this.b; }\n",
            true,
        ),
        (
            "a.ts",
            "export function a(x) { return log(x > 3); }\n",
            false,
        ),
        (
            "a.ts",
            "export function a(x) { return b.map((y) => { return y > 3; }); }\n",
            false,
        ),
        (
            "a.ts",
            "export function a(x) { b({ c() { return x > 3; } }); }\n",
            false,
        ),
        (
            "a.ts",
            "export function a(x) { // return\n  x > 3 && b();\n}\n",
            false,
        ),
        (
            "a.php",
            "<?php\nfunction a($x) {\n    if ($x > 3) { log(0); }\n    return $x;\n}\n",
            false,
        ),
        (
            "a.php",
            "<?php\nfunction a($x) { return ($x > 3) || $b; }\n",
            true,
        ),
        (
            "a.py",
            "def a(x):\n    if x > 3: log(0)\n    return x\n",
            false,
        ),
        ("a.py", "def a(x):\n    return x > 3\n", true),
        (
            "a.py",
            "def a(x):\n    def b(y):\n        return y > 3\n    return b\n",
            false,
        ),
        ("a.py", "def a(x):\n    return x and (x > 3)\n", true),
    ];
    for (file, source, is_sure) in cases {
        let around = around(file, source);
        let all = found(file, source);
        let mutant = all.iter().find(|m| m.mutator == Mutator::Boundary).unwrap();
        let test = test(mutant, around);
        assert_eq!(
            test.contains("what it returns"),
            is_sure,
            "{source}: {test}"
        );
    }
}

#[test]
fn a_function_inside_another_one_goes_by_its_own_name() {
    let python = "def outer(a):\n    def deco(f):\n        def wrap(x):\n            f(x)\n        return wrap\n    return deco\n";
    let all = found("a.py", python);
    let around_it = around("a.py", python);
    let of = |name: &str| {
        let mut bodies = all.iter().filter(|m| m.mutator == Mutator::Block);
        let mutant = bodies.find(|m| m.function == name).unwrap();
        (mistake(mutant, around_it), test(mutant, around_it))
    };
    let (says, test) = of("outer.deco.wrap");
    assert_eq!(says, "the body of wrap() can be left out");
    assert_eq!(
        test,
        "Write a test of outer() that fails when the body of wrap() is left out."
    );
    assert_eq!(of("outer").0, "the whole body can be left out");
    let rust = "fn age() -> i32 { fn inner() -> i32 { b() } inner() }\n";
    let all = all_said("a.rs", rust);
    assert!(
        all.iter().any(|it| it == "inner() can always return 0"),
        "{all:#?}"
    );
    assert!(
        all.iter().any(|it| it == "it can always return 0"),
        "{all:#?}"
    );
}

#[test]
fn a_not_in_front_of_a_row_is_only_about_its_first_side_in_python() {
    let python = "def a(n):\n    while n > 0 and not done(n):\n        n = b(n)\n";
    let (says, _) = said("a.py", python, "not n > 0 and not done(n)");
    assert_eq!(
        says,
        "the first side of n > 0 and not done(n) can be the opposite"
    );
    let ts = "function a(n) { while (n && b(n)) { n = c(n); } }\n";
    let all = all_said("a.ts", ts);
    let says = "each side of n && b(n) can be the opposite";
    assert!(all.iter().any(|it| it == says), "{all:#?}");
}

#[test]
fn a_break_in_a_switch_does_not_stop_the_loop() {
    let of = |body: &str| {
        let source = format!("function a(b) {{ for (const c of b) {{ {body} }} }}\n");
        said("a.ts", &source, "break").0
    };
    assert_eq!(of("if (c) continue; d();"), "this loop can stop here");
    assert_eq!(
        of("switch (c) { case 1: continue; } d();"),
        "continue can be break"
    );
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
